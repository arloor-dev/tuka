package com.anonymous.stocknative.nativeapp.feature.realtime

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.widget.Toast
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.ExperimentalMaterialApi
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Tune
import androidx.compose.material.pullrefresh.PullRefreshIndicator
import androidx.compose.material.pullrefresh.pullRefresh
import androidx.compose.material.pullrefresh.rememberPullRefreshState
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import com.anonymous.stocknative.nativeapp.core.data.AuthManager
import com.anonymous.stocknative.nativeapp.core.util.EASTMONEY_APP_PACKAGE
import com.anonymous.stocknative.nativeapp.core.util.openAppUrlOrWeb
import com.anonymous.stocknative.nativeapp.core.util.resolveEastmoneyStockQuoteAppUrl
import com.anonymous.stocknative.nativeapp.ui.BannerTone
import com.anonymous.stocknative.nativeapp.ui.ErrorState
import com.anonymous.stocknative.nativeapp.ui.LoadingState
import com.anonymous.stocknative.nativeapp.ui.LoginCard
import com.anonymous.stocknative.nativeapp.ui.NoticeBanner
import com.anonymous.stocknative.nativeapp.ui.PageHorizontalPadding
import com.anonymous.stocknative.nativeapp.ui.Primary
import com.anonymous.stocknative.nativeapp.ui.PrimaryContainer
import com.anonymous.stocknative.nativeapp.ui.RequireAuth
import com.anonymous.stocknative.nativeapp.ui.SpacingMd
import com.anonymous.stocknative.nativeapp.ui.SpacingSm
import com.anonymous.stocknative.nativeapp.ui.TextSubtle
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import androidx.lifecycle.compose.collectAsStateWithLifecycle as collectState

@OptIn(ExperimentalMaterialApi::class, ExperimentalComposeUiApi::class)
@Composable
fun RealtimeScreen(
    viewModel: RealtimeViewModel,
    authManager: AuthManager,
    onOpenStockManager: () -> Unit,
) {
    val uiState by viewModel.uiState.collectState()
    val authState by authManager.state.collectState()
    var transientError by remember { mutableStateOf<String?>(null) }

    LaunchedEffect(authState.loading, authState.token, authState.user?.id) {
        if (!authState.loading && !authState.token.isNullOrBlank() && authState.user != null) {
            viewModel.refresh()
        }
    }

    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            when (event) {
                Lifecycle.Event.ON_START -> viewModel.startPolling()
                Lifecycle.Event.ON_STOP -> viewModel.stopPolling()
                else -> Unit
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            viewModel.stopPolling()
        }
    }

    RequireAuth(
        isLoggedIn = !authState.token.isNullOrBlank() && authState.user != null,
        isRestoring = authState.loading,
        loginContent = {
            LoginCard(
                authenticating = authState.authenticating,
                error = null,
                onLogin = { username, password ->
                    authManager.login(username, password)
                    viewModel.refresh()
                },
            )
        },
    ) {
        if (uiState.loading && uiState.payload == null) {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(PageHorizontalPadding),
                verticalArrangement = Arrangement.Center,
            ) {
                LoadingState("正在加载实时行情...")
            }
            return@RequireAuth
        }

        if (uiState.payload == null && !uiState.error.isNullOrBlank()) {
            ErrorState(
                message = uiState.error.orEmpty(),
                onRetry = { viewModel.refresh() },
            )
            return@RequireAuth
        }

        val refreshState = rememberPullRefreshState(
            refreshing = uiState.refreshing,
            onRefresh = { viewModel.refresh() },
        )

        val context = LocalContext.current
        val onCopyOverviewMetric: (String, String) -> Unit = remember(context) {
            { label, value ->
                val content = "$label：$value"
                if (copyToClipboard(context, content)) {
                    Toast.makeText(context, "已复制 $label", Toast.LENGTH_SHORT).show()
                } else {
                    transientError = "复制失败"
                }
            }
        }
        val stocks = remember(uiState.payload) {
            uiState.payload?.allStocksData?.filterNotNull().orEmpty()
        }
        val updatedLabel = remember(uiState.lastUpdatedAtMs) {
            uiState.lastUpdatedAtMs?.let { ts ->
                "更新 ${SimpleDateFormat("HH:mm:ss", Locale.US).format(Date(ts))}"
            } ?: "实时行情"
        }

        Box(
            modifier = Modifier
                .fillMaxSize()
                .semantics { testTagsAsResourceId = true }
                .pullRefresh(refreshState),
        ) {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(horizontal = PageHorizontalPadding),
                verticalArrangement = Arrangement.spacedBy(SpacingMd),
            ) {
                item {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(top = SpacingSm),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Text(
                            text = updatedLabel,
                            style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                            color = TextSubtle,
                        )
                        Row(
                            modifier = Modifier
                                .clip(RoundedCornerShape(999.dp))
                                .background(PrimaryContainer.copy(alpha = 0.72f))
                                .clickable(onClick = onOpenStockManager)
                                .testTag("realtime.manageButton")
                                .padding(horizontal = 12.dp, vertical = 6.dp),
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(4.dp),
                        ) {
                            Icon(
                                imageVector = Icons.Filled.Tune,
                                contentDescription = null,
                                tint = Primary,
                                modifier = Modifier.size(15.dp),
                            )
                            Text(
                                text = "持仓管理",
                                style = MaterialTheme.typography.labelLarge,
                                fontWeight = FontWeight.SemiBold,
                                color = Primary,
                            )
                        }
                    }
                }

                if (!uiState.error.isNullOrBlank()) {
                    item {
                        NoticeBanner(
                            text = uiState.error.orEmpty(),
                            tone = BannerTone.Error,
                        )
                    }
                }

                if (!transientError.isNullOrBlank()) {
                    item {
                        NoticeBanner(
                            text = transientError.orEmpty(),
                            tone = BannerTone.Error,
                        )
                    }
                }

                uiState.payload?.let { payload ->
                    item {
                        Column(
                            verticalArrangement = Arrangement.spacedBy(SpacingSm),
                        ) {
                            OverviewTopRow(
                                totalProfit = payload.statsData.totalProfit,
                                totalProfitRate = payload.statsData.totalProfitRate,
                                onCopyMetric = onCopyOverviewMetric,
                            )
                            OverviewMetricCapsule(
                                label = "总持仓",
                                value = formatGroupedAmount(payload.statsData.totalPositionValue, decimals = 0),
                                onClick = {
                                    onCopyOverviewMetric(
                                        "总持仓",
                                        formatGroupedAmount(payload.statsData.totalPositionValue, decimals = 0),
                                    )
                                },
                                modifier = Modifier.fillMaxWidth(),
                            )
                        }
                    }

                    item {
                        StockRealtimeTable(
                            stocks = stocks,
                            onOpenStock = { stock ->
                                val appUrl = resolveEastmoneyStockQuoteAppUrl(stock.market, stock.code)
                                val opened = openAppUrlOrWeb(
                                    context = context,
                                    appUrl = appUrl,
                                    webUrl = stock.url,
                                    appPackageName = EASTMONEY_APP_PACKAGE,
                                )
                                if (!opened) {
                                    transientError = "打开股票链接失败"
                                }
                            },
                        )
                    }
                }

                item {
                    Spacer(modifier = Modifier.height(SpacingMd))
                }
            }

            PullRefreshIndicator(
                refreshing = uiState.refreshing,
                state = refreshState,
                modifier = Modifier.align(Alignment.TopCenter),
            )
        }
    }
}

private fun copyToClipboard(context: Context, content: String): Boolean {
    return try {
        val clipboardManager =
            context.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return false
        val clipData = ClipData.newPlainText("realtime-overview", content)
        clipboardManager.setPrimaryClip(clipData)
        true
    } catch (_: Throwable) {
        false
    }
}
