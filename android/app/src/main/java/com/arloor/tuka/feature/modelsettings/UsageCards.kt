package com.arloor.tuka.feature.modelsettings

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalUriHandler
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
internal fun UsageBar(percent: Int) {
    val color = when {
        percent >= 90 -> Danger
        percent >= 70 -> Warning
        else -> Primary
    }
    Box(Modifier.fillMaxWidth().height(5.dp).clip(RoundedCornerShape(5.dp)).background(Border)) {
        Box(Modifier.fillMaxWidth(percent.coerceIn(0, 100) / 100f).fillMaxHeight().background(color))
    }
}

@Composable
private fun UsageHeader(title: String, usage: Usage<*>, enabled: Boolean, refresh: () -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Heading(title, Modifier.weight(1f))
        if (usage.loading) LoadingSpinner(Modifier.size(18.dp))
        else Action("usage.refresh", if (usage.error == null) "刷新用量" else "重试", enabled, click = refresh)
    }
    if (usage.error != null) {
        if (usage.data != null) Badge("刷新失败 · 显示上次数据", Warning)
        else Hint("用量查询失败 · ${usage.error}", Danger)
    }
}

@Composable
internal fun OpenCodeUsageCard(usage: Usage<OpenCodeUsageSnapshot>, refresh: () -> Unit) {
    Panel("opencode.usage") {
        UsageHeader("套餐用量", usage, true, refresh)
        val data = usage.data ?: return@Panel
        val now = rememberNow()
        Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
            listOf(Triple("5 小时", data.rolling, data.resetsAt.rolling), Triple("本周", data.weekly, data.resetsAt.weekly),
                Triple("本月", data.monthly, data.resetsAt.monthly)).forEachIndexed { i, (label, percent, reset) ->
                Column(Modifier.weight(1f).tag("opencode.meter.$i").background(CardVariant, RoundedCornerShape(10.dp))
                    .padding(SpacingSm), verticalArrangement = Arrangement.spacedBy(SpacingSm)) {
                    Hint(label)
                    Text("$percent%", style = MaterialTheme.typography.titleLarge)
                    UsageBar(percent)
                    resetSeconds(reset)?.let { Hint(formatResetCountdown(it, now)) }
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
    Panel("oauth") {
        val tone = when {
            status.needsReauth || (status.connected && !status.planUsageGranted) -> Warning
            status.connected -> Success
            else -> TextSubtle
        }
        Badge("● $title", tone)
        UsageHeader("Codex 订阅用量", state.codex, (status.connected || accounts.isNotEmpty()) && state.permissions.manageOAuth) {
            vm.refreshUsage(only = "openai")
        }
        if (status.lastError.isNotBlank()) Hint(status.lastError, Danger)
        if (accounts.isEmpty() && status.connected) {
            Hint(listOf(status.email.ifBlank { status.name }, status.planType).filter(String::isNotBlank).joinToString(" · "))
            if (usage != null) CodexMeters(usage)
        }
        if (accounts.isEmpty() && !status.connected) Hint("当前实例尚未登录 ChatGPT 账号，请在桌面端「模型与密钥 → OpenAI」完成 Sign in with ChatGPT 登录，或切换为 API Key 模式。")
        accounts.forEach { account ->
            val active = account.active || account.id == status.activeAccountId
            Panel("oauth.account.${account.id}", active = active) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Hint("● ", if (account.needsReauth || !account.planUsageGranted) Warning else Success)
                    Heading(account.email.ifBlank { account.name.ifBlank { "ChatGPT 账号" } }, Modifier.weight(1f))
                    if (active) Badge("当前使用", Success)
                    else Action("oauth.switch.${account.id}", "切换", !dirty && !state.saving && state.permissions.manageOAuth) {
                        vm.switchAccount(account.id)
                    }
                }
                if (account.needsReauth) Badge("需重登", Warning)
                else if (!account.planUsageGranted) Badge("缺少额度权限", Warning)
                val duplicate = accounts.count { it.email.equals(account.email, true) } > 1
                val workspace = account.chatgptAccountId.ifBlank { account.id }.takeLast(6)
                Row(horizontalArrangement = Arrangement.spacedBy(SpacingSm), verticalAlignment = Alignment.CenterVertically) {
                    if (account.planType.isNotBlank()) Badge(account.planType.replaceFirstChar { it.uppercase() }, Primary)
                    if (duplicate) Hint("Workspace · $workspace") else if (account.name.isNotBlank()) Hint(account.name)
                }
                if (account.lastError.isNotBlank()) Hint(account.lastError, Danger)
                if (usage != null && account.id == matched) CodexMeters(usage)
            }
        }
        if (usage != null && accounts.isNotEmpty() && matched == null) {
            if (!usage.available) CodexMeters(usage)
            else Hint("宿主机 ~/.codex/auth.json 登录账号与当前账号列表不匹配，无法关联用量。", Warning)
        }
        if (status.connected || accounts.isNotEmpty()) Hint("如需新增 ChatGPT 账号、重新授权或退出登录，请在桌面端「模型与密钥」中操作。")
    }
    var expanded by remember { mutableStateOf(false) }
    val uri = LocalUriHandler.current
    Panel("oauth.policy") {
        Item("oauth.policy.toggle", "Sign in with ChatGPT 官方政策说明", expanded = expanded) { expanded = !expanded }
        if (expanded) {
            Hint("OpenAI 官方政策说明：Sign in with ChatGPT 允许开源本地应用经您授权直接使用 Plus / Pro / Business 套餐内的 ChatGPT / Codex 订阅额度（不会访问您的聊天记录与 Memory）。令牌仅保存在本机 0600 文件中，直连官方接口并自动使用本地上下文压缩；您可随时在 ChatGPT 设置中限制每周用量或撤销授权。")
            Action("oauth.terms", "官方条款 ↗") { uri.openUri("https://openai.com/policies/sign-in-with-chatgpt-terms/") }
            Action("oauth.devkit", "DevKit ↗") { uri.openUri("https://github.com/openai/sign-in-with-chatgpt-devkit") }
            Action("oauth.limits", "管理 ChatGPT 用量上限 ↗") { uri.openUri("https://chatgpt.com/settings/usage") }
        }
    }
}

@Composable
private fun CodexMeters(data: CodexUsageSnapshot) {
    if (!data.available) {
        Hint(if (data.reason in listOf("expired", "token_expired")) "本机 Codex CLI 登录凭据已过期，请在桌面端重新登录后刷新"
            else data.message.ifBlank { "无法查询用量，请检查宿主机 ~/.codex/auth.json 登录状态" }, Warning)
        return
    }
    val now = rememberNow()
    if (data.limitReached) Badge("已达上限", Danger)
    if (data.windows.isEmpty()) Hint(if (data.credits?.unlimited == true) "无限额度" else "当前无窗口限制")
    data.windows.sortedBy { it.limitWindowSeconds.takeIf { n -> n > 0 } ?: Long.MAX_VALUE }.forEach {
        Row(Modifier.tag("codex.window.${it.id}"), verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(SpacingSm)) {
            Heading(formatCodexWindowTitle(it.limitWindowSeconds, it.id))
            Hint(resetSeconds(it.resetAt)?.let { time -> formatResetCountdown(time, now) }.orEmpty(), modifier = Modifier.weight(1f))
            Heading("${it.usedPercent.coerceIn(0, 100)}%")
        }
        UsageBar(it.usedPercent)
    }
}
