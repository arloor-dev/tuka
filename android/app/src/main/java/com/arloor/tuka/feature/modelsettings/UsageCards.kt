package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.OpenInNew
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.ui.*
import kotlinx.coroutines.delay

@Composable
private fun rememberNow(): Long {
    val now by produceState(System.currentTimeMillis() / 1000) {
        while (true) {
            delay(15_000)
            value = System.currentTimeMillis() / 1000
        }
    }
    return now
}

@Composable
private fun usageColor(percent: Int) = when {
    percent >= 90 -> Danger
    percent >= 70 -> Warning
    else -> Primary
}

@Composable
internal fun UsageBar(percent: Int) {
    val color = usageColor(percent)
    Box(Modifier.fillMaxWidth().height(5.dp).clip(RoundedCornerShape(999.dp)).background(Border.copy(alpha = 0.75f))) {
        Box(Modifier.fillMaxWidth(percent.coerceIn(0, 100) / 100f).fillMaxHeight().clip(RoundedCornerShape(999.dp)).background(color))
    }
}

@Composable
private fun UsageHeader(title: String, usage: Usage<*>, enabled: Boolean, refresh: () -> Unit) {
    Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
        Heading(title, Modifier.weight(1f))
        if (usage.loading) {
            LoadingSpinner(Modifier.size(18.dp), strokeWidth = 2.dp)
        } else {
            TonalButton("usage.refresh", if (usage.error == null) "刷新用量" else "重试", Icons.Default.Refresh, enabled, click = refresh)
        }
    }
    if (usage.error != null) {
        if (usage.data != null) Badge("刷新失败 · 显示上次数据", Warning)
        else CalloutStrip("用量查询失败：${usage.error}", Danger)
    }
}

@Composable
internal fun OpenCodeUsageCard(usage: Usage<OpenCodeUsageSnapshot>, refresh: () -> Unit) {
    Panel("opencode.usage") {
        UsageHeader("套餐用量", usage, true, refresh)
        val data = usage.data ?: run {
            if (!usage.loading && usage.error == null) Hint("点击右上角刷新查看当前套餐用量", TextSubtle)
            return@Panel
        }
        val now = rememberNow()
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
            listOf(
                Triple("5 小时", data.rolling, data.resetsAt.rolling),
                Triple("本周", data.weekly, data.resetsAt.weekly),
                Triple("本月", data.monthly, data.resetsAt.monthly),
            ).forEachIndexed { i, (label, percent, reset) ->
                val tileShape = RoundedCornerShape(12.dp)
                val pctColor = if (percent >= 70) usageColor(percent) else TextPrimary
                Column(
                    Modifier.weight(1f).tag("opencode.meter.$i")
                        .clip(tileShape).background(CardVariant)
                        .border(0.75.dp, Border.copy(alpha = 0.6f), tileShape)
                        .padding(horizontal = 10.dp, vertical = 10.dp),
                    verticalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    Text(label, style = MaterialTheme.typography.labelMedium, color = TextMuted)
                    Text(
                        "$percent%",
                        style = MaterialTheme.typography.titleLarge,
                        fontWeight = FontWeight.SemiBold,
                        color = pctColor,
                    )
                    UsageBar(percent)
                    resetSeconds(reset)?.let {
                        Text(
                            formatCompactResetCountdown(it, now),
                            style = MaterialTheme.typography.labelSmall,
                            color = TextSubtle,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                    }
                }
            }
        }
    }
}

@Composable
internal fun OAuthAccounts(vm: ModelSettingsViewModel, state: ModelSettingsState, dirty: Boolean) {
    val status = state.settings?.openAiOAuth ?: OpenAiOAuthStatus()
    val accounts = status.accounts
    val usage = state.codex.data
    val matched = usage?.let { matchCodexUsageAccount(it, accounts) }
    val title = when {
        status.needsReauth -> "需重登"
        status.connected && !status.planUsageGranted -> "缺少额度权限"
        status.connected -> if (accounts.isEmpty()) "已连接" else "已连接 · ${accounts.size} 个账号"
        else -> "未登录"
    }
    val tone = when {
        status.needsReauth || (status.connected && !status.planUsageGranted) -> Warning
        status.connected -> Success
        else -> TextSubtle
    }
    Panel("oauth") {
        Row(
            Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingSm),
        ) {
            Badge(title, tone, showDot = true)
            Spacer(Modifier.weight(1f))
            if (status.connected || accounts.isNotEmpty()) {
                if (state.codex.loading) {
                    LoadingSpinner(Modifier.size(18.dp), strokeWidth = 2.dp)
                } else {
                    TonalButton(
                        "usage.refresh",
                        if (state.codex.error == null) "刷新用量" else "重试",
                        Icons.Default.Refresh,
                        enabled = state.permissions.manageOAuth,
                    ) { vm.refreshUsage(only = "openai") }
                }
            }
        }
        if (state.codex.error != null) {
            if (state.codex.data != null) Badge("用量刷新失败 · 显示上次数据", Warning)
            else CalloutStrip("Codex 用量查询失败：${state.codex.error}", Danger)
        }
        if (status.lastError.isNotBlank()) CalloutStrip(status.lastError, Danger)

        if (accounts.isEmpty() && status.connected) {
            Hint(listOf(status.email.ifBlank { status.name }, status.planType).filter(String::isNotBlank).joinToString(" · "))
            if (usage != null) CodexMeters(usage)
        }
        if (accounts.isEmpty() && !status.connected) {
            CalloutStrip(
                "当前实例尚未登录 ChatGPT 账号，请在桌面端「模型与密钥 → OpenAI」完成 Sign in with ChatGPT 登录，或切换为 API Key 模式。",
                Primary,
            )
        }

        accounts.forEach { account ->
            val active = account.active || account.id == status.activeAccountId
            val acctShape = RoundedCornerShape(12.dp)
            val acctBg = if (active) PrimaryContainer.copy(alpha = 0.22f) else Background
            val acctBorder = if (active) Primary.copy(alpha = 0.50f) else Border
            Column(
                modifier = Modifier.fillMaxWidth().clip(acctShape).background(acctBg)
                    .border(if (active) 1.25.dp else 1.dp, acctBorder, acctShape)
                    .tag("oauth.account.${account.id}").padding(SpacingMd),
                verticalArrangement = Arrangement.spacedBy(SpacingSm),
            ) {
                Row(
                    Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(SpacingSm),
                ) {
                    StatusDot(if (account.needsReauth || !account.planUsageGranted) Warning else Success, size = 8.dp)
                    Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                        Text(
                            account.email.ifBlank { account.name.ifBlank { "ChatGPT 账号" } },
                            style = MaterialTheme.typography.titleSmall,
                            fontWeight = FontWeight.SemiBold,
                            color = TextPrimary,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        val duplicate = accounts.count { it.email.equals(account.email, true) } > 1
                        val workspace = account.chatgptAccountId.ifBlank { account.id }.takeLast(6)
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalAlignment = Alignment.CenterVertically) {
                            if (account.planType.isNotBlank()) Badge(account.planType.replaceFirstChar { it.uppercase() }, Primary)
                            if (duplicate) Hint("Workspace · $workspace", TextSubtle)
                            else if (account.name.isNotBlank() && !account.name.equals(account.email, true)) Hint(account.name, TextSubtle)
                            if (account.needsReauth) Badge("需重登", Warning)
                            else if (!account.planUsageGranted) Badge("缺少额度权限", Warning)
                        }
                    }
                    if (active) {
                        Badge("当前使用", Success, showDot = true)
                    } else {
                        TonalButton(
                            "oauth.switch.${account.id}",
                            "切换",
                            enabled = !dirty && !state.saving && state.permissions.manageOAuth,
                        ) { vm.switchAccount(account.id) }
                    }
                }
                if (account.lastError.isNotBlank()) Hint(account.lastError, Danger)
                if (usage != null && account.id == matched) {
                    HorizontalDivider(color = Border.copy(alpha = 0.65f))
                    CodexMeters(usage)
                }
            }
        }

        if (usage != null && accounts.isNotEmpty() && matched == null) {
            if (!usage.available) CodexMeters(usage)
            else CalloutStrip("宿主机 ~/.codex/auth.json 登录账号与以上账号不匹配，未关联用量。", Warning)
        }
        if (status.connected || accounts.isNotEmpty()) {
            Hint("如需新增账号、重新授权或退出登录，请在桌面端「模型与密钥」中操作。", TextSubtle)
        }
    }

    var expanded by remember { mutableStateOf(false) }
    val uri = LocalUriHandler.current
    GroupedCard("oauth.policy") {
        GroupRow("oauth.policy.toggle", "Sign in with ChatGPT 官方政策说明", expanded = expanded) {
            expanded = !expanded
        }
        if (expanded) {
            GroupDivider()
            Column(Modifier.padding(SpacingLg), verticalArrangement = Arrangement.spacedBy(SpacingMd)) {
                Hint("OpenAI 官方政策说明：Sign in with ChatGPT 允许开源本地应用经您授权直接使用 Plus / Pro / Business 套餐内的 ChatGPT / Codex 订阅额度（不会访问您的聊天记录与 Memory）。令牌仅保存在本机 0600 文件中，直连官方接口并自动使用本地上下文压缩；您可随时在 ChatGPT 设置中限制每周用量或撤销授权。")
                @OptIn(ExperimentalLayoutApi::class)
                FlowRow(horizontalArrangement = Arrangement.spacedBy(SpacingSm), verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                    OutlineChipButton("oauth.terms", "官方条款", trailingIcon = Icons.AutoMirrored.Filled.OpenInNew) {
                        uri.openUri("https://openai.com/policies/sign-in-with-chatgpt-terms/")
                    }
                    OutlineChipButton("oauth.devkit", "DevKit", trailingIcon = Icons.AutoMirrored.Filled.OpenInNew) {
                        uri.openUri("https://github.com/openai/sign-in-with-chatgpt-devkit")
                    }
                    OutlineChipButton("oauth.limits", "管理用量上限", trailingIcon = Icons.AutoMirrored.Filled.OpenInNew) {
                        uri.openUri("https://chatgpt.com/settings/usage")
                    }
                }
            }
        }
    }
}

@Composable
private fun CodexMeters(data: CodexUsageSnapshot) {
    if (!data.available) {
        CalloutStrip(
            if (data.reason in listOf("expired", "token_expired")) "本机 Codex CLI 登录凭据已过期，请在桌面端重新登录后刷新"
            else data.message.ifBlank { "无法查询用量，请检查宿主机 ~/.codex/auth.json 登录状态" },
            Warning,
        )
        return
    }
    val now = rememberNow()
    if (data.limitReached) Badge("已达上限", Danger)
    if (data.windows.isEmpty()) Hint(if (data.credits?.unlimited == true) "无限额度" else "当前无窗口限制", TextSubtle)
    Column(verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
        data.windows.sortedBy { it.limitWindowSeconds.takeIf { n -> n > 0 } ?: Long.MAX_VALUE }.forEach { w ->
            val pct = w.usedPercent.coerceIn(0, 100)
            val pctColor = if (pct >= 70) usageColor(pct) else TextPrimary
            Column(Modifier.tag("codex.window.${w.id}"), verticalArrangement = Arrangement.spacedBy(5.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
                    Text(formatCodexWindowTitle(w.limitWindowSeconds, w.id), style = MaterialTheme.typography.labelLarge,
                        fontWeight = FontWeight.Medium, color = TextPrimary)
                    Text(
                        resetSeconds(w.resetAt)?.let { time -> formatResetCountdown(time, now) }.orEmpty(),
                        style = MaterialTheme.typography.labelSmall,
                        color = TextSubtle,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    Text("$pct%", style = MaterialTheme.typography.labelLarge, fontWeight = FontWeight.SemiBold, color = pctColor)
                }
                UsageBar(pct)
            }
        }
    }
}
