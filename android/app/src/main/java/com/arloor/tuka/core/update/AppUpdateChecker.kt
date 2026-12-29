package com.arloor.tuka.core.update

import android.content.Context
import com.arloor.tuka.BuildConfig
import com.arloor.tuka.core.data.MobileApiRepository
import com.arloor.tuka.core.model.AppReleaseCheckResult
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext

enum class UpdateChannel(val key: String, val label: String, val description: String) {
    Stable("stable", "稳定版", "仅接收经过验证的正式版本"),
    Alpha("alpha", "尝鲜版 Alpha", "同时接收稳定版和 Alpha，更新更频繁，可能不稳定");

    fun accepts(version: String, declared: String?): Boolean {
        val target = when {
            stableVersion.matches(version) -> Stable
            alphaVersion.matches(version) -> Alpha
            else -> return false
        }
        return (declared == null || declared == target.key) && (target == Stable || this == Alpha)
    }

    companion object {
        private const val CORE = """(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)"""
        private val stableVersion = Regex(CORE)
        private val alphaVersion = Regex("""$CORE-alpha\.[1-9]\d*""")

        fun initial(saved: String?, installed: String): UpdateChannel =
            entries.find { it.key == saved } ?: if (saved == null && alphaVersion.matches(installed)) Alpha else Stable
    }
}

data class AppUpdateCheckState(
    val channel: UpdateChannel = UpdateChannel.Stable,
    val checking: Boolean = false,
    val info: AppReleaseCheckResult? = null,
    val error: String? = null,
)

/**
 * 应用级检查更新：启动后异步检查，回到前台时按最小间隔复查，并在进程存活期间定时轮询。
 */
class AppUpdateChecker(
    context: Context,
    private val mobileApiRepository: MobileApiRepository,
) {
    private val appContext = context.applicationContext
    // Channel changes and result publication run on Main; only the HTTP call runs on IO.
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var request: Job? = null
    private val prefs = appContext.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
    private val initialChannel = UpdateChannel.initial(prefs.getString(KEY_CHANNEL, null), BuildConfig.VERSION_NAME)
    private val _state = MutableStateFlow(AppUpdateCheckState(channel = initialChannel))
    val state: StateFlow<AppUpdateCheckState> = _state.asStateFlow()

    init {
        if (initialChannel == UpdateChannel.Alpha && !prefs.contains(KEY_CHANNEL)) {
            prefs.edit().putString(KEY_CHANNEL, initialChannel.key).remove(KEY_LAST_CHECK_AT).apply()
        }
        scope.launch {
            while (isActive) {
                check(force = false)
                delay(PERIODIC_CHECK_INTERVAL_MS)
            }
        }
    }

    fun checkNow() { check(force = true) }
    fun onAppForeground() { check(force = false) }

    fun setChannel(channel: UpdateChannel) {
        if (channel == state.value.channel) return
        request?.cancel()
        prefs.edit().putString(KEY_CHANNEL, channel.key).remove(KEY_LAST_CHECK_AT).apply()
        _state.value = AppUpdateCheckState(channel = channel)
        check(force = true)
    }

    private fun check(force: Boolean) {
        if (request?.isActive == true) return
        val last = prefs.getLong(KEY_LAST_CHECK_AT, 0L)
        if (!force && last > 0 && System.currentTimeMillis() - last < AUTO_CHECK_MIN_INTERVAL_MS) return
        val channel = state.value.channel
        request = scope.launch {
            _state.update { it.copy(checking = true, error = null) }
            val result = runCatching {
                val info = withContext(Dispatchers.IO) {
                    mobileApiRepository.checkAppRelease(BuildConfig.VERSION_NAME, BuildConfig.VERSION_CODE, channel.key)
                }
                require(channel.accepts(info.latestVersion, info.latestChannel)) { "更新版本与所选通道不符" }
                val newer = info.latestVersionCode == null || info.latestVersionCode > BuildConfig.VERSION_CODE
                info.copy(hasUpdate = info.hasUpdate && newer)
            }
            ensureActive() // A cancelled response must not overwrite a newer channel, even after A → B → A.
            prefs.edit().putLong(KEY_LAST_CHECK_AT, System.currentTimeMillis()).apply()
            _state.update {
                it.copy(
                    checking = false,
                    info = result.getOrNull() ?: if (force) null else it.info,
                    error = if (force) result.exceptionOrNull()?.let { err -> err.message ?: "检查更新失败" } else null,
                )
            }
        }
    }

    private companion object {
        const val PREFS_NAME = "app_update_checker"
        const val KEY_CHANNEL = "channel"
        const val KEY_LAST_CHECK_AT = "last_check_at"
        const val AUTO_CHECK_MIN_INTERVAL_MS = 30 * 60 * 1000L
        const val PERIODIC_CHECK_INTERVAL_MS = 4 * 60 * 60 * 1000L
    }
}
