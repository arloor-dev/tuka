package com.arloor.tuka.ui

import android.content.res.Configuration
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.systemBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.BarChart
import androidx.compose.material.icons.filled.QueryStats
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material.icons.filled.SmartToy
import androidx.compose.material3.DrawerValue
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalDrawerSheet
import androidx.compose.material3.ModalNavigationDrawer
import androidx.compose.material3.Scaffold
import androidx.compose.material3.ScaffoldDefaults
import androidx.compose.material3.Text
import androidx.compose.material3.rememberDrawerState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalConfiguration
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.testTag
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTagsAsResourceId
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.ViewModelStoreOwner
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.navigation.NavGraph.Companion.findStartDestination
import androidx.navigation.compose.NavHost
import androidx.navigation.compose.navigation
import com.arloor.tuka.feature.modelsettings.*
import androidx.navigation.compose.composable
import androidx.navigation.compose.currentBackStackEntryAsState
import androidx.navigation.compose.rememberNavController
import com.arloor.tuka.core.data.HomeTab
import com.arloor.tuka.core.model.StockRankItem
import com.arloor.tuka.core.util.formatFloatMarketCap
import com.arloor.tuka.core.util.formatRate
import com.arloor.tuka.core.util.stripStockCodePrefixForDisplay
import com.arloor.tuka.di.AppContainer
import com.arloor.tuka.feature.agent.AgentDrawerSheetContent
import com.arloor.tuka.feature.agent.AgentScreen
import com.arloor.tuka.feature.agent.AgentViewModel
import com.arloor.tuka.feature.agent.TukaTargetManagerSheet
import com.arloor.tuka.feature.memories.MemoryListScreen
import com.arloor.tuka.feature.memories.MemoryListViewModel
import com.arloor.tuka.feature.realtime.RealtimeScreen
import com.arloor.tuka.feature.realtime.RealtimeViewModel
import com.arloor.tuka.feature.schedules.ScheduleListScreen
import com.arloor.tuka.feature.schedules.ScheduleListViewModel
import com.arloor.tuka.feature.settings.SettingsScreen
import com.arloor.tuka.feature.settings.SettingsViewModel
import com.arloor.tuka.feature.skills.SkillListScreen
import com.arloor.tuka.feature.skills.SkillListViewModel
import com.arloor.tuka.feature.stockmanager.StockManagerScreen
import com.arloor.tuka.feature.stockmanager.StockManagerViewModel
import com.arloor.tuka.feature.stockrank.StockRankScreen
import com.arloor.tuka.feature.stockrank.StockRankViewModel
import kotlinx.coroutines.launch
import kotlin.math.abs

private data class NavItem(
    val route: String,
    val label: String,
    val icon: ImageVector,
)

// 紧凑型底部导航栏内容高度，并配合 navigationBarsPadding 保留完整手势栏留白，不再硬裁切 M3 NavigationBar。
private val BottomNavigationContentHeight = 58.dp

private val tabItems = listOf(
    NavItem(
        route = HomeTab.StockRank.route,
        label = HomeTab.StockRank.label,
        icon = Icons.Default.QueryStats,
    ),
    NavItem(
        route = HomeTab.Realtime.route,
        label = HomeTab.Realtime.label,
        icon = Icons.Default.BarChart,
    ),
    NavItem(
        route = HomeTab.Agent.route,
        label = HomeTab.Agent.label,
        icon = Icons.Default.SmartToy,
    ),
    NavItem(
        route = HomeTab.Settings.route,
        label = HomeTab.Settings.label,
        icon = Icons.Default.Settings,
    ),
)

@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun TukaApp(container: AppContainer) {
    // 仅在全新启动时读取；修改偏好和 Activity 重建时保留当前导航栈。
    val startDestination = rememberSaveable { container.appPreferences.homeTab.route }
    val navController = rememberNavController()
    val navBackStackEntry by navController.currentBackStackEntryAsState()
    val currentRoute = navBackStackEntry?.destination?.route
    val modelSettingsRoute = currentRoute?.startsWith("model_settings") == true
    val authState by container.authManager.state.collectAsStateWithLifecycle()
    val isLoggedIn = !authState.token.isNullOrBlank() && authState.user != null

    // Activity 级作用域并在 NavHost 之外提前创建：应用恢复登录态后即可预取模型设置，
    // 不必等用户首次进入 AI 助手页面才开始加载。
    val owner = LocalContext.current as ViewModelStoreOwner
    val agentViewModel = rememberViewModel(viewModelStoreOwner = owner) {
        AgentViewModel(
            targetStore = container.tukaTargetStore,
            agentRepository = container.agentRepository,
            keepAlive = container.agentStreamKeepAlive,
            json = container.json,
            appPreferences = container.appPreferences,
            networkChanges = container.networkMonitor.changes,
        )
    }

    val drawerState = rememberDrawerState(DrawerValue.Closed)
    val scope = rememberCoroutineScope()
    val canOpenAgentDrawer = currentRoute == HomeTab.Agent.route
    var subpageTargetManagerOpen by remember { mutableStateOf(false) }

    LaunchedEffect(canOpenAgentDrawer) {
        if (!canOpenAgentDrawer && drawerState.isOpen) {
            drawerState.close()
        }
    }

    val navigateToTab: (String) -> Unit = { route ->
        navController.navigate(route) {
            popUpTo(navController.graph.findStartDestination().id) {
                saveState = true
            }
            launchSingleTop = true
            restoreState = true
        }
    }

    val lifecycleOwner = LocalLifecycleOwner.current
    DisposableEffect(lifecycleOwner) {
        val observer = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_START) {
                container.appUpdateChecker.onAppForeground()
                container.authManager.onAppForeground()
            } else if (event == Lifecycle.Event.ON_STOP) {
                container.authManager.onAppBackground()
            }
        }
        lifecycleOwner.lifecycle.addObserver(observer)
        onDispose {
            lifecycleOwner.lifecycle.removeObserver(observer)
            container.authManager.onAppBackground()
        }
    }
    // 键盘升起时让底部导航栏高度随 IME inset 连续收缩(收缩过程正好被键盘覆盖,
    // 不可见),避免"键盘完全收起后导航栏突然出现"造成的页面跳变;同时聊天页的
    // imePadding 不再与导航栏内边距叠加,输入框得以紧贴键盘。
    val density = LocalDensity.current
    val imeBottomPx = WindowInsets.ime.getBottom(density).toFloat()
    val navBarHeightPx = with(density) { BottomNavigationContentHeight.toPx() } +
        WindowInsets.systemBars.getBottom(density).toFloat()
    val keyboardCover = if (navBarHeightPx > 0f) {
        (imeBottomPx / navBarHeightPx).coerceIn(0f, 1f)
    } else {
        0f
    }

    val drawerModifier = if (LocalConfiguration.current.orientation == Configuration.ORIENTATION_LANDSCAPE) {
        Modifier.width(420.dp)
    } else {
        Modifier.fillMaxWidth(0.84f)
    }
    var drawerWidthPx by remember { mutableIntStateOf(0) }
    val drawerVisible by remember(drawerState) {
        derivedStateOf {
            val offset = drawerState.currentOffset
            val draggedIntoView = drawerWidthPx > 0 && offset.isFinite() && abs(offset) < drawerWidthPx - 0.5f
            drawerState.isOpen ||
                drawerState.targetValue != DrawerValue.Closed ||
                drawerState.isAnimationRunning ||
                draggedIntoView
        }
    }

    ModalNavigationDrawer(
        drawerState = drawerState,
        gesturesEnabled = canOpenAgentDrawer,
        drawerContent = {
            // 始终挂载 ModalDrawerSheet，保证未登录时也测量正确宽度（Closed 偏移为 -width），
            // 避免登录瞬间宽度从 0 突变为 84% 时抽屉偏移停留在 0f 而误弹出。
            ModalDrawerSheet(
                modifier = drawerModifier.onSizeChanged { drawerWidthPx = it.width },
                drawerContainerColor = Card,
                drawerContentColor = TextPrimary,
            ) {
                AgentDrawerSheetContent(
                    viewModel = agentViewModel,
                    drawerVisible = drawerVisible,
                    onCloseDrawer = { scope.launch { drawerState.close() } },
                )
            }
        },
    ) {
        Scaffold(
            containerColor = Background,
            // 定时任务、长期记忆的表单自己处理 IME/系统栏，避免和 Scaffold 底 inset 叠出空隙。
            contentWindowInsets = if (modelSettingsRoute || currentRoute == "schedules" || currentRoute == "memories") {
                WindowInsets(0, 0, 0, 0)
            } else {
                ScaffoldDefaults.contentWindowInsets
            },
            bottomBar = {
                if (!modelSettingsRoute && currentRoute !in setOf("stock_manager", "skills", "schedules", "memories")) {
                    val barHeight = with(density) { (navBarHeightPx * (1f - keyboardCover)).toDp() }
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .height(barHeight)
                            .clipToBounds()
                            .background(Card),
                    ) {
                        Column(
                            modifier = Modifier
                                .fillMaxWidth()
                                .navigationBarsPadding(),
                        ) {
                            HorizontalDivider(color = Border.copy(alpha = 0.7f))
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(BottomNavigationContentHeight)
                                    .semantics { testTagsAsResourceId = true },
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                tabItems.forEach { item ->
                                    val isSelected = currentRoute == item.route
                                    StockBottomNavItem(
                                        item = item,
                                        selected = isSelected,
                                        onClick = { navigateToTab(item.route) },
                                        modifier = Modifier
                                            .weight(1f)
                                            .fillMaxHeight()
                                            .testTag("nav.${item.route}"),
                                    )
                                }
                            }
                        }
                    }
                }
            },
        ) { innerPadding ->
            NavHost(
                navController = navController,
                startDestination = startDestination,
                enterTransition = { EnterTransition.None },
                exitTransition = { ExitTransition.None },
                popEnterTransition = { EnterTransition.None },
                popExitTransition = { ExitTransition.None },
                modifier = Modifier.padding(innerPadding),
            ) {
                composable("stock_rank") {
                    val viewModel = rememberViewModel {
                        StockRankViewModel(
                            mobileApiRepository = container.mobileApiRepository,
                        )
                    }
                    StockRankScreen(
                        viewModel = viewModel,
                        onAskAi = { item ->
                            agentViewModel.openNewConversationWithDraft(buildAskAiPrompt(item))
                            navigateToTab(HomeTab.Agent.route)
                        },
                    )
                }

                composable("realtime") {
                    val viewModel = rememberViewModel {
                        RealtimeViewModel(
                            authManager = container.authManager,
                            mobileApiRepository = container.mobileApiRepository,
                            realtimeRepository = container.realtimeRepository,
                        )
                    }
                    RealtimeScreen(
                        viewModel = viewModel,
                        authManager = container.authManager,
                        onOpenStockManager = { navController.navigate("stock_manager") },
                    )
                }

                composable("agent") {
                    AgentScreen(
                        viewModel = agentViewModel,
                        attachmentDownloader = container.agentAttachmentDownloader,
                        onOpenDrawer = { scope.launch { drawerState.open() } },
                    )
                }

                composable("settings") {
                    val viewModel = rememberViewModel {
                        SettingsViewModel(
                            authManager = container.authManager,
                            targetStore = container.tukaTargetStore,
                            agentRepository = container.agentRepository,
                            appUpdateChecker = container.appUpdateChecker,
                            appPreferences = container.appPreferences,
                        )
                    }
                    SettingsScreen(
                        viewModel = viewModel,
                        authManager = container.authManager,
                        onOpenSkills = { navController.navigate("skills") },
                        onOpenModelSettings = { navController.navigate("model_settings") },
                        onOpenSchedules = { navController.navigate("schedules") },
                        onOpenMemories = { navController.navigate("memories") },
                    )
                }

                navigation(route = "model_settings", startDestination = "model_settings/hub") {
                    listOf("hub", "provider/{id}", "responses/{id}", "subagents", "web_search").forEach { page ->
                        composable("model_settings/$page") { entry ->
                            val parent = remember(entry) { navController.getBackStackEntry("model_settings") }
                            val vm = rememberViewModel(viewModelStoreOwner = parent) {
                                ModelSettingsViewModel(container.agentRepository)
                            }
                            val state by vm.ui.collectAsStateWithLifecycle()
                            val back: () -> Unit = { navController.popBackStack() }
                            val id = entry.arguments?.getString("id").orEmpty()
                            androidx.compose.runtime.key(state.generation, if (page == "hub") null else state.settings?.revision) {
                                when {
                                    page == "hub" -> ModelSettingsScreen(vm, state, back,
                                        navigate = { navController.navigate("model_settings/$it") },
                                        switchTarget = { subpageTargetManagerOpen = true })
                                    state.loading -> LoadingState("正在加载配置…")
                                    !state.editable -> LaunchedEffect(Unit) { back() }
                                    page == "provider/{id}" -> ProviderConfigScreen(id, vm, state, back)
                                    page == "responses/{id}" -> ThirdPartyResponsesScreen(id, vm, state, back)
                                    page == "subagents" -> SubagentModelsScreen(vm, state, back)
                                    page == "web_search" -> WebSearchSettingsScreen(vm, state, back)
                                }
                            }
                        }
                    }
                }

                composable("memories") {
                    val viewModel = rememberViewModel {
                        MemoryListViewModel(
                            targetStore = container.tukaTargetStore,
                            agentRepository = container.agentRepository,
                        )
                    }
                    MemoryListScreen(
                        viewModel = viewModel,
                        onBack = { navController.popBackStack() },
                        onOpenTargetManager = { subpageTargetManagerOpen = true },
                    )
                }

                composable("schedules") {
                    val viewModel = rememberViewModel {
                        ScheduleListViewModel(
                            targetStore = container.tukaTargetStore,
                            agentRepository = container.agentRepository,
                        )
                    }
                    ScheduleListScreen(
                        viewModel = viewModel,
                        onBack = { navController.popBackStack() },
                        onOpenTargetManager = { subpageTargetManagerOpen = true },
                    )
                }

                composable("skills") {
                    val viewModel = rememberViewModel {
                        SkillListViewModel(
                            authManager = container.authManager,
                            agentRepository = container.agentRepository,
                        )
                    }
                    SkillListScreen(
                        viewModel = viewModel,
                        onBack = { navController.popBackStack() },
                    )
                }

                composable(
                    route = "stock_manager",
                ) {
                    val viewModel = rememberViewModel {
                        StockManagerViewModel(
                            authManager = container.authManager,
                            mobileApiRepository = container.mobileApiRepository,
                            realtimeRepository = container.realtimeRepository,
                        )
                    }
                    StockManagerScreen(
                        viewModel = viewModel,
                        authManager = container.authManager,
                        onBack = { navController.popBackStack() },
                    )
                }
            }
        }
    }

    if (subpageTargetManagerOpen) {
        val agentUiState by agentViewModel.uiState.collectAsStateWithLifecycle()
        TukaTargetManagerSheet(
            targets = agentUiState.targets,
            activeTargetId = agentUiState.activeTarget.id,
            healthByTargetId = agentUiState.targetHealthById,
            onRefreshHealth = agentViewModel::probeAllTargets,
            onCancelRefreshHealth = agentViewModel::cancelProbeAllTargets,
            onSelectTarget = agentViewModel::selectTarget,
            onSaveTarget = agentViewModel::upsertTarget,
            onDeleteTarget = agentViewModel::deleteTarget,
            onTestTarget = agentViewModel::testTarget,
            onDismiss = { subpageTargetManagerOpen = false },
        )
    }
}

@Composable
private fun StockBottomNavItem(
    item: NavItem,
    selected: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val interactionSource = remember { MutableInteractionSource() }
    Column(
        modifier = modifier
            .semantics {
                this.selected = selected
            }
            .clickable(
                interactionSource = interactionSource,
                indication = null,
                role = Role.Tab,
                onClick = onClick,
            )
            .padding(vertical = 4.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
    ) {
        Box(
            modifier = Modifier
                .width(52.dp)
                .height(28.dp)
                .clip(RoundedCornerShape(14.dp))
                .background(if (selected) PrimaryContainer else Color.Transparent),
            contentAlignment = Alignment.Center,
        ) {
            Icon(
                imageVector = item.icon,
                contentDescription = null,
                tint = if (selected) Primary else TextSubtle,
                modifier = Modifier.size(21.dp),
            )
        }
        Text(
            text = item.label,
            style = MaterialTheme.typography.labelSmall,
            color = if (selected) Primary else TextSubtle,
            fontWeight = if (selected) FontWeight.SemiBold else FontWeight.Normal,
            maxLines = 1,
            overflow = TextOverflow.Ellipsis,
        )
    }
}

private fun buildAskAiPrompt(item: StockRankItem): String {
    val code = stripStockCodePrefixForDisplay(item.code)
    val parts = mutableListOf("人气排名第 ${item.currentRank}")
    item.dayChange?.takeIf { it.isFinite() }?.let { change ->
        val whole = change.toLong()
        val formatted = if (kotlin.math.abs(change - whole.toDouble()) < 0.000001) {
            if (whole > 0) "+$whole" else "$whole"
        } else {
            String.format(java.util.Locale.US, "%+.2f", change)
        }
        parts += "1天人气变化 $formatted"
    }
    item.realtimeData?.let { rt ->
        rt.bankuai?.trim()?.takeIf { it.isNotEmpty() }?.let { parts += "板块 $it" }
        rt.priceChangeRate?.takeIf { it.isFinite() }?.let { parts += "涨跌幅 ${formatRate(it)}" }
        rt.floatMarketCapitalization?.takeIf { it.isFinite() && it > 0.0 }?.let {
            parts += "流通市值 ${formatFloatMarketCap(it)}"
        }
    }
    val headline = item.todayPosts.firstOrNull()?.postTitle?.trim()?.takeIf { it.isNotEmpty() }
    val headlineClause = if (headline != null) "，今日相关资讯/公告提到「$headline」" else ""
    return "请帮我分析一下 ${item.name}（$code）：当前${parts.joinToString("、")}$headlineClause。请结合近期走势、基本面与消息面总结关注要点和主要风险。"
}
