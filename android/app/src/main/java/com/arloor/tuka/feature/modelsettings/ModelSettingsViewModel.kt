package com.arloor.tuka.feature.modelsettings

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import com.arloor.tuka.core.agent.*
import com.arloor.tuka.core.network.ApiException
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.*
import kotlinx.serialization.json.*

internal data class Usage<T>(
    val data: T? = null,
    val loading: Boolean = false,
    val lastAttempt: Long? = null,
    val error: String? = null,
) {
    fun canRefresh(now: Long, interval: Long) = !loading &&
        (lastAttempt == null || interval == 0L || now - lastAttempt >= interval)
}

internal data class CatalogState(
    val data: AgentProviderCatalogResponse? = null,
    val loading: Boolean = false,
    val error: String? = null,
)

internal data class ModelSettingsState(
    val generation: Int = 0,
    val permissions: TukaCapabilitiesPermissions = TukaCapabilitiesPermissions(),
    val settings: PublicSettings? = null,
    val runtime: AgentSettings = AgentSettings("", emptyList()),
    val loading: Boolean = true,
    val saving: Boolean = false,
    val conflict: Boolean = false,
    val error: String? = null,
    val notice: String? = null,
    val catalogs: Map<String, CatalogState> = emptyMap(),
    val openCode: Usage<OpenCodeUsageSnapshot> = Usage(),
    val codex: Usage<CodexUsageSnapshot> = Usage(),
) {
    val editable get() = permissions.editSettings && settings != null
    val connections get() = settings?.connections(runtime).orEmpty()
    val searchCredentials get() = connections.associate {
        (if (it.id == "deepseek") "deepseek_native" else it.id) to SearchCredential(it.configured)
    }
}

internal class ModelSettingsViewModel(private val repo: AgentRepository) : ViewModel() {
    private val state = MutableStateFlow(ModelSettingsState())
    val ui = state.asStateFlow()
    private var target = unconfiguredTukaTarget()
    private var instance = ""
    private val catalogJobs = mutableMapOf<String, Job>()
    private val usageJobs = mutableMapOf<String, Job>()
    private var session = SupervisorJob(viewModelScope.coroutineContext.job)
    private fun launchRequest(block: suspend CoroutineScope.() -> Unit) = viewModelScope.launch(session, block = block)

    init {
        viewModelScope.launch {
            repo.targets.map { it.activeTarget }.distinctUntilChanged().collect {
                target = it
                instance = ""
                reload(true)
            }
        }
        viewModelScope.launch {
            repo.targetHealth.collect {
                val current = repo.getTargetHealth(target)?.instanceId.orEmpty()
                if (instance.isNotBlank() && current.isNotBlank() && instance != current) {
                    instance = ""
                    reload(true)
                }
            }
        }
        viewModelScope.launch {
            repo.settingsUpdates.collect { event ->
                if (target.id == event.targetId && event.baseUrl == target.baseUrl) {
                    state.update { it.copy(runtime = event.settings) }
                }
            }
        }
    }

    fun refresh() {
        if (!state.value.loading && !state.value.saving) reload(false)
    }

    private fun reload(reset: Boolean, syncModels: Boolean = false) {
        session.cancel()
        catalogJobs.clear()
        usageJobs.clear()
        session = SupervisorJob(viewModelScope.coroutineContext.job)
        val previous = state.value
        state.value = ModelSettingsState(generation = previous.generation + 1)
        val active = target
        if (!active.isConfigured) {
            state.update { it.copy(loading = false, error = "尚未配置有效的 Tuka 连接目标") }
            return
        }
        launchRequest {
            try {
                val caps = repo.getCapabilities(active)
                instance = caps.instanceId
                val (settings, runtime) = coroutineScope {
                    val models = async { if (syncModels) repo.refreshModelSettings(active) else repo.getSettings(active) }
                    val full = try {
                        repo.getFullSettings(active)
                    } catch (e: ApiException) {
                        if (caps.permissions.editSettings || e.statusCode !in listOf(403, 404, 405)) throw e
                        null
                    }
                    full to models.await()
                }
                val keep = !reset && previous.settings?.revision == settings?.revision
                state.update {
                    it.copy(loading = false, settings = settings, runtime = runtime, permissions = caps.permissions,
                        openCode = if (keep) previous.openCode.copy(loading = false) else Usage(),
                        codex = if (keep) previous.codex.copy(loading = false) else Usage())
                }
                refreshUsage(if (reset) 30_000 else 0)
                preloadCatalogs()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                state.update { it.copy(loading = false, error = e.message ?: "读取配置失败") }
            }
        }
    }

    private fun preloadCatalogs() {
        val current = state.value
        val providers = current.settings?.subagentModels?.specs()?.values.orEmpty().map { it.provider } +
            current.runtime.defaultModel
        providers.distinct().filter { it.isNotBlank() && it in current.runtime.models }.forEach { catalog(it) }
    }

    fun dismiss() = state.update { it.copy(error = null, conflict = false, notice = null) }

    private fun mutate(done: () -> Unit, action: suspend (TukaTarget) -> PublicSettings?) {
        val current = state.value
        if (current.loading || current.saving || current.conflict || target != repo.targets.value.activeTarget) return
        if (instance.isNotEmpty() && repo.getTargetHealth(target)?.instanceId != instance) {
            reload(true)
            return
        }
        state.update { it.copy(saving = true, error = null, notice = null) }
        val active = target
        launchRequest {
            try {
                val result = action(active)
                ensureActive()
                state.update { it.copy(settings = result, saving = false, catalogs = emptyMap()) }
                catalogJobs.values.forEach { it.cancel() }
                catalogJobs.clear()
                preloadCatalogs()
                refreshUsage(30_000)
                done()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (e is AgentRepository.ModelSyncFailure) {
                    reload(true, syncModels = true)
                    state.update { it.copy(notice = e.message) }
                    return@launchRequest
                }
                val conflict = e is ApiException && e.statusCode == 409 &&
                    e.message in listOf("settings_conflict", "instance_changed")
                state.update { it.copy(saving = false, conflict = conflict,
                    error = if (conflict) null else e.message ?: "保存失败") }
            }
        }
    }

    fun save(patch: JsonObject, done: () -> Unit = {}) {
        val current = state.value
        if (patch.isEmpty() || (!current.editable && patch.keys != setOf("defaultModel"))) return
        val revision = current.settings?.revision.orEmpty()
        if (current.editable && revision.isEmpty()) {
            state.update { it.copy(error = "目标未提供配置版本，请刷新或更新目标端") }
            return
        }
        mutate(done) { active ->
            val result = repo.updateSettings(patch, revision, active)
            if (result.restartRequired) state.update { it.copy(notice = "部分更改需要在宿主机重启引擎后生效") }
            if ("opencode-go" in patch) {
                usageJobs.remove("opencode-go")?.cancel()
                state.update { it.copy(openCode = Usage()) }
            }
            result.settings
        }
    }

    fun chooseDefault(id: String) = save(buildJsonObject { put("defaultModel", id) })

    private suspend fun settingsAfterWrite(active: TukaTarget): PublicSettings = try {
        repo.getFullSettings(active)
    } catch (e: CancellationException) {
        throw e
    } catch (e: Exception) {
        throw AgentRepository.ModelSyncFailure(e)
    }

    fun chooseModel(model: String, level: String) {
        val current = state.value
        mutate({}) { active ->
            val result = repo.updateModelChoice(current.runtime.defaultModel, model, level, active)
            state.update { it.copy(runtime = result) }
            if (current.settings == null) null else settingsAfterWrite(active)
        }
    }

    fun switchAccount(id: String) {
        if (!state.value.permissions.manageOAuth) return
        mutate({}) { active ->
            repo.switchOpenAiOAuthAccount(id, active)
            settingsAfterWrite(active)
        }
    }

    fun catalog(id: String, force: Boolean = false) {
        val old = state.value.catalogs[id] ?: CatalogState()
        if (old.loading || (!force && old.data != null)) return
        fun publish(value: CatalogState) = state.update { it.copy(catalogs = it.catalogs + (id to value)) }
        publish(old.copy(loading = true, error = null))
        val active = target
        catalogJobs[id] = launchRequest {
            try {
                val result = if (force && state.value.editable) {
                    repo.discoverModels(ProviderCatalogRequest(state.value.settings!!.source(id)), active)
                } else repo.getModelCatalog(id, active)
                publish(CatalogState(result))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                publish(old.copy(error = e.message ?: "目录加载失败"))
            }
        }
    }

    // Draft requests live only for the lifetime of their form and never populate the saved catalog.
    suspend fun preview(request: ProviderCatalogRequest, generation: Int): AgentProviderCatalogResponse {
        check(state.value.editable && state.value.generation == generation && target == repo.targets.value.activeTarget)
        val active = target
        return viewModelScope.async(session) { repo.discoverModels(request, active) }.let { job ->
            try { job.await() } finally { job.cancel() }
        }
    }

    fun refreshUsage(interval: Long = 0, only: String? = null) {
        val current = state.value
        val settings = current.settings ?: return
        if (!current.editable) return
        val active = target
        val now = System.nanoTime() / 1_000_000
        fun <T> fetch(id: String, previous: Usage<T>, read: suspend () -> T, publish: (Usage<T>) -> Unit) {
            if ((only != null && only != id) || !previous.canRefresh(now, interval)) return
            val started = previous.copy(loading = true, lastAttempt = now, error = null)
            publish(started)
            usageJobs[id] = launchRequest {
                try {
                    publish(started.copy(loading = false, data = read()))
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    publish(started.copy(loading = false, error = e.message ?: "查询失败"))
                }
            }
        }
        if (settings.opencodeGo.hasApiKey || "opencode-go" in current.runtime.models) {
            fetch("opencode-go", current.openCode, { repo.getOpenCodeUsage(active) }) { value ->
                state.update { it.copy(openCode = value) }
            }
        }
        val status = settings.openAiOAuth
        if (current.permissions.manageOAuth && status != null && (status.connected || status.accounts.isNotEmpty())) {
            fetch("openai", current.codex, { repo.getCodexUsage(active) }) { value ->
                state.update { it.copy(codex = value) }
            }
        }
    }
}
