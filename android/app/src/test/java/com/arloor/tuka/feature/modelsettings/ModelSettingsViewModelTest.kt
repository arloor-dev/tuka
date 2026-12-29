package com.arloor.tuka.feature.modelsettings

import androidx.lifecycle.viewModelScope
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.di.createAppJson
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.setMain
import kotlinx.serialization.json.*
import okhttp3.*
import okhttp3.ResponseBody.Companion.toResponseBody
import okio.Buffer
import org.junit.After
import org.junit.Assert.*
import org.junit.Before
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class ModelSettingsViewModelTest {
    private val main = Executors.newSingleThreadExecutor().asCoroutineDispatcher()
    private val target = TukaTarget("one", "test", "https://fixture.invalid", "test".repeat(10))
    private val targets = MutableStateFlow(TukaTargetState(listOf(target)))
    private val calls = CopyOnWriteArrayList<Request>()
    @Volatile private var denied = 0
    @Volatile private var edit = true
    @Volatile private var conflict = false
    @Volatile private var failRefresh = false
    @Volatile private var usageFailure = false
    @Volatile private var version = 1
    @Volatile private var blockUsage = false
    private val started = CountDownLatch(2)
    private val release = CountDownLatch(1)
    private val cancelled = CountDownLatch(2)
    private val client = OkHttpClient.Builder().eventListener(object : EventListener() {
        override fun canceled(call: Call) {
            if (call.request().url.encodedPath.endsWith("/usage")) cancelled.countDown()
        }
    }).addInterceptor { chain ->
        val request = chain.request()
        calls.add(request)
        val path = request.url.encodedPath.removePrefix("/api/chat/")
        var code = 200
        val first = request.url.host == "fixture.invalid"
        if (first && blockUsage && path.endsWith("/usage")) {
            started.countDown()
            release.await(8, TimeUnit.SECONDS)
        }
        val body = when {
            path == "capabilities" && denied != 0 && request.header("Authorization")!!.startsWith("Tuka-Instance") -> {
                code = denied
                "{}"
            }
            path == "capabilities" -> """{"instanceId":"${request.url.host}","permissions":{"editSettings":$edit,"manageOAuth":$edit}}"""
            path == "settings" && request.method == "PUT" && conflict -> {
                code = 409
                """{"code":"settings_conflict","message":"settings_conflict"}"""
            }
            path == "settings" -> {
                if (request.method == "PUT") version++
                val providers = if (first) ""","openAiOAuth":{"connected":true},"opencode-go":{"hasApiKey":true}""" else ""
                """{"settings":{"revision":"r$version","defaultModel":"openai"$providers}}"""
            }
            path == "models" && failRefresh -> {
                failRefresh = false
                code = 503
                "{}"
            }
            path == "models" -> """{"defaultModel":"openai","models":[{"name":"openai","chatModel":{"id":"gpt","thinkingLevel":"high"}}]}"""
            path == "model-catalog" -> """{"models":[{"id":"saved"}]}"""
            path == "settings/models" -> """{"models":[{"id":"preview"}]}"""
            path == "auth/openai/switch" -> """{"status":{"activeAccountId":"other"}}"""
            usageFailure && path.endsWith("/usage") -> { code = 503; "{}" }
            path == "auth/openai/usage" -> """{"available":true}"""
            path == "settings/opencode-go/usage" -> """{"rolling":1,"weekly":2,"monthly":3}"""
            else -> "{}"
        }
        Response.Builder().request(request).protocol(Protocol.HTTP_1_1).code(code)
            .message("fixture").body(body.toResponseBody()).build()
    }.build()
    private val repo = AgentRepository(client, createAppJson(), targets)
    private lateinit var vm: ModelSettingsViewModel

    @Before fun setup() = Dispatchers.setMain(main)

    @After fun teardown() {
        release.countDown()
        runBlocking(main) { if (::vm.isInitialized) vm.viewModelScope.coroutineContext.job.cancelAndJoin() }
        Dispatchers.resetMain()
        main.close()
        client.dispatcher.executorService.shutdown()
    }

    private suspend fun launchPage(): ModelSettingsState {
        vm = withContext(main) { ModelSettingsViewModel(repo) }
        return withTimeout(5000) { vm.ui.first { !it.loading } }
    }

    @Test fun directAuthAndExpectedInstanceOnOrdinaryAndManagementRequests() = runBlocking {
        assertTrue(repo.probeTargetHealth(target).directManagerAuth)
        repo.getCapabilities()
        repo.getSettings()
        repo.getFullSettings()
        repo.discoverModels(ProviderCatalogRequest("openai"))
        repo.getOpenCodeUsage()
        repo.getCodexUsage()
        assertEquals("other", repo.switchOpenAiOAuthAccount("other").activeAccountId)
        repo.updateModelChoice("openai", "gpt", "high")
        for (request in calls) {
            val path = request.url.encodedPath
            val probe = path.endsWith("/capabilities")
            assertEquals(if (probe) null else "fixture.invalid", request.header("Tuka-Expected-Instance"))
            val scheme = if (path == "/api/chat/models") "Bearer" else "Tuka-Instance"
            assertEquals("$scheme ${target.token}", request.header("Authorization"))
        }
        val switch = calls.single { it.url.encodedPath.endsWith("/switch") }
        assertEquals("POST", switch.method)
        assertEquals("""{"accountId":"other"}""", Buffer().also { switch.body!!.writeTo(it) }.readUtf8())
    }

    @Test fun allProbePathsFallbackOnlyOn401() = runBlocking {
        denied = 401
        repo.testTarget(target.baseUrl, target.token)
        repo.getCapabilities()
        assertFalse(repo.probeTargetHealth(target).directManagerAuth)
        repo.getFullSettings()
        val auth = calls.mapNotNull { it.header("Authorization")?.substringBefore(' ') }
        assertEquals(List(3) { listOf("Tuka-Instance", "Bearer") }.flatten() + "Bearer", auth)
        denied = 403
        val before = calls.size
        assertEquals(TukaConnectionState.AUTH_ERROR, repo.probeTargetHealth(target).state)
        assertEquals(before + 1, calls.size)
    }

    @Test fun relayAndLimitedPermissionsAlwaysUseBearer() = runBlocking {
        val relay = target.copy(token = "t2." + "a".repeat(64) + ".fixture")
        assertEquals("Bearer ${relay.token}", relay.authorization(true))
        edit = false
        assertFalse(launchPage().editable)
        withContext(main) {
            vm.save(buildJsonObject { put("grok", JsonObject(emptyMap())) })
            vm.chooseDefault("openai")
        }
        withTimeout(5000) { vm.ui.first { it.settings?.revision == "r2" } }
        assertEquals(1, calls.count { it.method == "PUT" })
        assertEquals("r1", calls.single { it.method == "PUT" }.header("If-Match"))
        assertTrue(calls.filterNot { it.url.encodedPath.endsWith("/capabilities") }.all {
            it.header("Authorization")!!.startsWith("Bearer ")
        })
    }

    @Test fun optimisticConflictRefreshAndSuccessfulBroadcast() = runBlocking {
        assertTrue(launchPage().editable)
        conflict = true
        withContext(main) { vm.chooseDefault("openai") }
        assertEquals("r1", withTimeout(5000) { vm.ui.first { it.conflict } }.settings?.revision)
        conflict = false
        version = 2
        withContext(main) { vm.refresh() }
        val fresh = withTimeout(5000) { vm.ui.first { it.settings?.revision == "r2" } }
        assertFalse(fresh.conflict)
        val event = async(start = CoroutineStart.UNDISPATCHED) { repo.settingsUpdates.first() }
        withContext(main) { vm.chooseDefault("openai") }
        assertEquals("openai", withTimeout(5000) { event.await() }.settings.defaultModel)
        withTimeout(5000) { vm.ui.first { it.settings?.revision == "r3" } }
        assertEquals(listOf("r1", "r2"), calls.filter { it.method == "PUT" }.map { it.header("If-Match") })
    }

    @Test fun successfulWriteWithFailedModelReadResyncsWithoutReplayingMutation() = runBlocking {
        launchPage()
        failRefresh = true
        val event = async(start = CoroutineStart.UNDISPATCHED) { repo.settingsUpdates.first() }
        withContext(main) { vm.chooseDefault("openai") }
        val fresh = withTimeout(5000) { vm.ui.first { it.settings?.revision == "r2" } }
        assertFalse(fresh.conflict)
        assertTrue(fresh.notice!!.contains("已生效"))
        assertEquals("openai", withTimeout(5000) { event.await() }.settings.defaultModel)
        assertEquals(1, calls.count { it.method == "PUT" })
    }

    @Test fun sameAddressNewInstanceClearsOldState() = runBlocking {
        val first = launchPage()
        val switch = repo.getTargetHealth(target)!!.capabilities!!.copy(instanceId = "other")
        repo.recordTargetOnline(target, switch)
        val fresh = withTimeout(5000) { vm.ui.first { !it.loading && it.generation > first.generation } }
        assertFalse(fresh.saving)
        assertEquals(2, calls.count { it.url.encodedPath.endsWith("/capabilities") })
    }

    @Test fun emptyTargetDoesNotAttemptNetwork() = runBlocking {
        targets.value = TukaTargetState()
        val state = launchPage()
        assertFalse(state.editable)
        assertNotNull(state.error)
        assertTrue(calls.isEmpty())
    }

    @Test fun previewIsolationAndFailedUsageRefreshRetainLastSnapshot() = runBlocking {
        val initial = launchPage()
        withTimeout(5000) { vm.ui.first { it.openCode.data != null && it.codex.data != null && it.catalogs["openai"]?.data != null } }
        val preview = withContext(main) { vm.preview(ProviderCatalogRequest("openai", "new"), initial.generation) }
        assertEquals("preview", preview.models.single().id)
        assertEquals("saved", vm.ui.value.catalogs["openai"]!!.data!!.models.single().id)
        usageFailure = true
        withContext(main) { vm.refreshUsage() }
        val stale = withTimeout(5000) { vm.ui.first { it.openCode.error != null && it.codex.error != null } }
        assertEquals(1, stale.openCode.data?.rolling)
        assertTrue(stale.codex.data!!.available)
    }

    @Test fun independentUsageCallsOverlapAndTargetSwitchCancelsBoth() = runBlocking {
        blockUsage = true
        val first = launchPage()
        assertTrue(started.await(5, TimeUnit.SECONDS))
        targets.value = TukaTargetState(listOf(target.copy(id = "two", baseUrl = "https://second.invalid")))
        assertTrue(cancelled.await(5, TimeUnit.SECONDS))
        val next = withTimeout(5000) { vm.ui.first { !it.loading && it.generation > first.generation } }
        release.countDown()
        assertNull(next.codex.data)
        assertNull(next.openCode.data)
        assertEquals("second.invalid", calls.last().header("Tuka-Expected-Instance"))
    }
}
